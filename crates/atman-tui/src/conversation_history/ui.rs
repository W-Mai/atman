//! Native history menus retain immutable selections and use the shared form and composer.

use super::*;
use crate::composer::branches::RecoveryKey;
use crate::{
    ControlSender, UiState,
    app::{AppState, OutputItem},
    input::InputEditor,
};
use atman_proto::history::{self as wire, ForkLocation, ForkProgress};
use atman_runtime::flow_store::{
    history_operation::HistoryOperationStatus,
    source_capture::{ConversationBranchId, ConversationCutoff, SourceSelection},
};

#[derive(Clone)]
pub(crate) struct CapturedTurn {
    boundary: TurnBoundary,
    label: String,
    workflow: Option<(
        u64,
        Box<atman_proto::conversation::ConversationUsageLocator>,
    )>,
}

#[derive(Clone)]
enum TurnBoundary {
    Native {
        head: HistoryHead,
        source: SourceSelection,
        cutoff: Box<ConversationCutoff>,
    },
    Remote(Box<ForkSourceReviewRequest>),
}

impl CapturedTurn {
    fn input(&self) -> Option<Uuid> {
        match &self.boundary {
            TurnBoundary::Native { cutoff, .. } => match &**cutoff {
                ConversationCutoff::BeforeUserTurn { input, .. } => Some(*input),
                _ => None,
            },
            TurnBoundary::Remote(review) => match review.cutoff.as_ref()? {
                atman_proto::history::ConversationCutoff::BeforeUserTurn { input, .. } => {
                    Some(*input)
                }
                _ => None,
            },
        }
    }
}

pub(crate) enum Intent {
    Turn(CapturedTurn),
    Turns,
    Branches,
}

#[derive(Clone)]
enum Action {
    Close,
    Turn(CapturedTurn),
    Turns(usize),
    Review {
        head: HistoryHead,
        target: HistoryOperationTarget,
        label: Option<String>,
    },
    Send(Command),
    Draft(RecoveryKey),
    OpenFork(atman_proto::flows::FlowAddress),
    Overview,
}

struct Menu {
    id: Uuid,
    options: Vec<Action>,
    progress_head: Option<HistoryHead>,
}

#[derive(PartialEq, Eq)]
enum OperationStage {
    Preparing,
    Stopping,
    Ready,
    Aborted,
    Applied,
}

struct Operation {
    id: Uuid,
    stage: OperationStage,
    resume: Command,
    recovery_input: Option<Uuid>,
}

struct ReviewedChange {
    id: Uuid,
    revert: bool,
    active: bool,
    goal: bool,
    queued: usize,
    affected_turns: Option<usize>,
    recoverable_inputs: Vec<Uuid>,
    command: Command,
}

impl From<HistoryOperationRecord> for Operation {
    fn from(record: HistoryOperationRecord) -> Self {
        let stage = match record.status {
            HistoryOperationStatus::Preparing => OperationStage::Preparing,
            HistoryOperationStatus::Stopping => OperationStage::Stopping,
            HistoryOperationStatus::Ready { .. } => OperationStage::Ready,
            HistoryOperationStatus::Aborted { .. } => OperationStage::Aborted,
            HistoryOperationStatus::Applied { .. } => OperationStage::Applied,
        };
        let recovery_input = match &record.request.target {
            HistoryOperationTarget::Revert { cutoff, .. } => match &**cutoff {
                ConversationCutoff::BeforeUserTurn { input, .. } => Some(*input),
                _ => None,
            },
            _ => None,
        };
        Self {
            id: record.request.id,
            stage,
            resume: Command::Confirm(Box::new(record.request)),
            recovery_input,
        }
    }
}

impl From<wire::HistoryOperationRecord> for Operation {
    fn from(record: wire::HistoryOperationRecord) -> Self {
        let stage = match record.status {
            wire::HistoryOperationStatus::Preparing => OperationStage::Preparing,
            wire::HistoryOperationStatus::Stopping => OperationStage::Stopping,
            wire::HistoryOperationStatus::Ready { .. } => OperationStage::Ready,
            wire::HistoryOperationStatus::Aborted { .. } => OperationStage::Aborted,
            wire::HistoryOperationStatus::Applied { .. } => OperationStage::Applied,
        };
        let recovery_input = match &record.request.target {
            wire::HistoryTarget::Revert { cutoff, .. } => match &**cutoff {
                wire::ConversationCutoff::BeforeUserTurn { input, .. } => Some(*input),
                _ => None,
            },
            _ => None,
        };
        Self {
            id: record.request.request_id,
            stage,
            resume: Command::RemoteConfirm(Box::new(record.request)),
            recovery_input,
        }
    }
}

#[derive(Default)]
pub(crate) struct State {
    pub(crate) pending: Pending,
    pub(crate) intent: Option<Intent>,
    menu: Option<Menu>,
    last: Option<Command>,
    operation: Option<Operation>,
    review_label: Option<String>,
    recoveries: Vec<RecoveryKey>,
    candidates: Vec<(Uuid, Vec<Uuid>)>,
    recovery_requested: std::collections::HashSet<(Uuid, Uuid)>,
    fork_request: Option<Box<CreateForkRequest>>,
}

pub(crate) fn capture_turn(app: &AppState, index: usize) -> Option<CapturedTurn> {
    if app.question.is_some() || app.conversation_closed {
        return None;
    }
    let boundary = if let Some(review) = app.items.remote_fork_boundary(index) {
        TurnBoundary::Remote(Box::new(review))
    } else {
        TurnBoundary::Native {
            head: app.items.snapshot()?.status.history_head.clone()?,
            source: app.items.source_selection()?,
            cutoff: Box::new(app.items.user_turn_boundary(index)?.clone()),
        }
    };
    let text = match app.items.get(index)? {
        OutputItem::UserTurn {
            text, presentation, ..
        }
        | OutputItem::Interjection {
            text, presentation, ..
        } => presentation
            .as_ref()
            .map_or(text.as_str(), |value| value.prompt.as_str()),
        _ => return None,
    };
    let label = crate::width::truncate(text, 64).replace(['\n', '\r'], " ");
    Some(CapturedTurn {
        boundary,
        label,
        workflow: app
            .items
            .remote_workflow_at(index)
            .map(|(row, locator)| (row, Box::new(locator))),
    })
}

pub(crate) fn update(ui: &mut UiState, editor: &mut InputEditor, controls: Option<&ControlSender>) {
    let mut state = std::mem::take(&mut ui.app.conversation_history);
    let result = (|| {
        if let Some(result) = state.pending.response.take() {
            state.response(ui, editor, controls, result)?;
        }
        if let Some((id, selected)) = ui.wm.modals.form_modal.take_history_action()
            && state.menu.as_ref().is_some_and(|menu| menu.id == id)
            && let Some(menu) = state.menu.take()
            && let Some(action) = selected.and_then(|index| menu.options.get(index)).cloned()
        {
            state.action(ui, editor, controls, action)?;
        }
        if state.visible(ui)
            && let Some(previous) = state
                .menu
                .as_ref()
                .and_then(|menu| menu.progress_head.as_ref())
            && ui
                .app
                .items
                .installed_history()
                .is_some_and(|(_, head)| head != previous)
        {
            state.progress(ui)?;
        }
        if let Some(intent) = state.intent.take() {
            if ui.app.question.is_some() || ui.app.items.is_archive() || ui.app.conversation_closed
            {
                return Err("Open an executable conversation for history actions".into());
            }
            if state.pending.running {
                state.progress(ui)?;
            } else {
                match intent {
                    Intent::Turn(turn) => state.turn(ui, turn)?,
                    Intent::Turns => state.turns(ui, ui.app.items.len())?,
                    Intent::Branches => state.send(ui, controls, Command::Pending, true)?,
                }
            }
        }
        Ok::<(), String>(())
    })();
    if let Err(error) = result {
        ui.app.push_note(error, crate::app::NoteLevel::Error);
    }
    ui.app.conversation_history = state;
}

impl State {
    fn visible(&self, ui: &UiState) -> bool {
        self.menu
            .as_ref()
            .is_some_and(|menu| ui.wm.modals.form_modal.owns_history(menu.id))
    }

    fn show(
        &mut self,
        ui: &mut UiState,
        prompt: String,
        choices: Vec<(String, Action)>,
        loading: bool,
    ) -> Result<(), String> {
        if self.visible(ui) {
            ui.wm.modals.form_modal.close();
        }
        let id = Uuid::now_v7();
        ui.wm.modals.form_modal.open_history(
            id,
            prompt,
            choices.iter().map(|(label, _)| label.clone()).collect(),
            loading,
        )?;
        self.menu = Some(Menu {
            id,
            options: choices.into_iter().map(|(_, action)| action).collect(),
            progress_head: None,
        });
        Ok(())
    }

    fn send(
        &mut self,
        ui: &mut UiState,
        controls: Option<&ControlSender>,
        command: Command,
        visible: bool,
    ) -> Result<(), String> {
        if self.pending.running && !matches!(command, Command::Abort(_)) {
            return Err("A history request is already pending".into());
        }
        let controls = controls.ok_or("History controls are unavailable")?;
        if ui.app.question.is_some() || ui.app.items.is_archive() {
            return Err("Open an executable conversation for history actions".into());
        }
        let ticket = controls
            .send_tracked(crate::TuiControl::ConversationHistory(command.clone()))
            .map_err(|error| error.to_string())?
            .ok_or("History requires a native view")?;
        self.pending.ticket = Some(ticket);
        self.pending.running = true;
        if let Command::ForkCreate(request) = &command {
            self.fork_request = Some(request.clone());
        }
        self.last = Some(command);
        if visible {
            self.show(
                ui,
                "Preparing".into(),
                vec![("Hide".into(), Action::Close)],
                true,
            )?;
        }
        Ok(())
    }

    fn turn(&mut self, ui: &mut UiState, turn: CapturedTurn) -> Result<(), String> {
        self.review_label = Some(turn.label.clone());
        let mut choices = match turn.boundary {
            TurnBoundary::Native {
                head,
                source,
                cutoff,
            } => vec![(
                "↶ Revert to here".into(),
                Action::Review {
                    head,
                    target: HistoryOperationTarget::Revert {
                        observed: source,
                        cutoff,
                        branch: ConversationBranchId::random(),
                    },
                    label: Some(turn.label.clone()),
                },
            )],
            TurnBoundary::Remote(review) => {
                let mut choices = Vec::new();
                if let Some(cutoff) = review.cutoff.clone() {
                    self.review_label = Some(turn.label.clone());
                    choices.push((
                        "↶ Revert to here".into(),
                        Action::Send(Command::RemoteReview(Box::new(
                            wire::HistoryReviewRequest {
                                flow: review.observed.flow.clone(),
                                request_id: Uuid::now_v7(),
                                expected_head: review.expected_head.clone(),
                                target: wire::HistoryTarget::Revert {
                                    observed: review.observed.clone(),
                                    cutoff: Box::new(cutoff),
                                    branch: Uuid::now_v7(),
                                },
                            },
                        ))),
                    ));
                }
                choices.push((
                    "⑂ Fork Session here".into(),
                    Action::Send(Command::ForkReview(review)),
                ));
                choices
            }
        };
        if let Some((row, locator)) = turn.workflow {
            choices.push((
                "View Workflow".into(),
                Action::Send(Command::RemoteWorkflow { row, locator }),
            ));
        }
        choices.push(("⑂ Branches".into(), Action::Overview));
        choices.push(("Close".into(), Action::Close));
        self.show(ui, format!("Before\n{}", turn.label), choices, false)
    }

    fn turns(&mut self, ui: &mut UiState, before: usize) -> Result<(), String> {
        let mut choices = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut next = 0;
        for index in (0..before.min(ui.app.items.len())).rev().take(512) {
            next = index;
            if let Some(turn) = capture_turn(&ui.app, index)
                && let Some(input) = turn.input()
                && seen.insert(input)
            {
                choices.push((turn.label.clone(), Action::Turn(turn)));
                if choices.len() == 32 {
                    break;
                }
            }
        }
        if next > 0 {
            choices.push(("Earlier".into(), Action::Turns(next)));
        }
        choices.push(("Close".into(), Action::Close));
        self.show(
            ui,
            "Revert to here · files unchanged".into(),
            choices,
            false,
        )
    }

    fn action(
        &mut self,
        ui: &mut UiState,
        editor: &mut InputEditor,
        controls: Option<&ControlSender>,
        action: Action,
    ) -> Result<(), String> {
        match action {
            Action::Close => Ok(()),
            Action::Turn(turn) => self.turn(ui, turn),
            Action::Turns(before) => self.turns(ui, before),
            Action::Review {
                head,
                target,
                label,
            } => {
                self.review_label = label;
                self.send(
                    ui,
                    controls,
                    Command::Review {
                        id: Uuid::now_v7(),
                        expected: head,
                        target,
                    },
                    true,
                )
            }
            Action::Send(command) => self.send(ui, controls, command, true),
            Action::Draft(key) => ui.app.exchange_recovered_draft(editor, &key),
            Action::OpenFork(flow) => {
                let crate::control::ViewAddress::Remote { host, .. } = &controls
                    .and_then(|controls| controls.binding())
                    .ok_or("The source view is disconnected")?
                    .flow
                else {
                    return Err("The Fork belongs to a remote Host".into());
                };
                ui.app.open_flow_hub = Some(crate::flow_hub::Action::Focus(
                    crate::control::ViewAddress::Remote {
                        host: host.clone(),
                        flow: atman_runtime::flow_store::FlowRef {
                            session_id: flow.session_id.0.into(),
                            instance_id: atman_rt::FlowInstanceId(flow.instance_id.into()),
                        },
                    },
                ));
                Ok(())
            }
            Action::Overview => {
                self.review_label = None;
                self.send(ui, controls, Command::Pending, true)
            }
        }
    }

    fn draft_choices(&self, ui: &UiState) -> Vec<(String, Action)> {
        let mut choices = Vec::new();
        for key in &self.recoveries {
            if let Some(selected) = ui.app.recovered_draft_selected(key) {
                let ordinal = self
                    .candidates
                    .iter()
                    .find(|(id, _)| *id == key.operation)
                    .and_then(|(_, inputs)| inputs.iter().position(|input| *input == key.input))
                    .map(|index| format!(" {}", index + 1))
                    .unwrap_or_default();
                choices.push((
                    format!(
                        "{}{}",
                        if selected {
                            "Return to draft"
                        } else {
                            "Edit recovered input"
                        },
                        ordinal
                    ),
                    Action::Draft(key.clone()),
                ));
            }
        }
        if let Some(record) = &self.operation
            && record.stage == OperationStage::Applied
            && let Some((operation, inputs)) =
                self.candidates.iter().find(|(id, _)| *id == record.id)
        {
            for (index, input) in inputs.iter().enumerate() {
                if !self
                    .recoveries
                    .iter()
                    .any(|key| key.operation == *operation && key.input == *input)
                {
                    choices.push((
                        format!("Recover input {}", index + 1),
                        Action::Send(Command::Recover {
                            operation: *operation,
                            input: *input,
                        }),
                    ));
                }
            }
        }
        choices
    }

    fn progress(&mut self, ui: &mut UiState) -> Result<(), String> {
        if self.pending.running
            && !matches!(
                self.last,
                Some(
                    Command::Confirm(_)
                        | Command::RemoteConfirm(_)
                        | Command::Status(_)
                        | Command::Abort(_)
                )
            )
        {
            return self.show(
                ui,
                "Preparing".into(),
                vec![("Hide".into(), Action::Close)],
                true,
            );
        }
        let mut choices = vec![("Hide".into(), Action::Close)];
        let label = if let Some(record) = &self.operation {
            match record.stage {
                OperationStage::Preparing | OperationStage::Stopping | OperationStage::Ready => {
                    choices.push((
                        "Abort history change".into(),
                        Action::Send(Command::Abort(record.id)),
                    ));
                    if !self.pending.running {
                        choices.push((
                            "Resume history change".into(),
                            Action::Send(record.resume.clone()),
                        ));
                    }
                    if record.stage == OperationStage::Stopping {
                        "Stopping · waiting for execution cleanup"
                    } else {
                        "Preparing history"
                    }
                }
                OperationStage::Applied => {
                    choices.push(("⑂ Restore branch".into(), Action::Overview));
                    "History changed · files unchanged"
                }
                OperationStage::Aborted => {
                    choices.push(("⑂ Branches".into(), Action::Overview));
                    "History change aborted · cancellation remains"
                }
            }
        } else {
            "Preparing"
        };
        choices.extend(self.draft_choices(ui));
        self.show(ui, label.into(), choices, self.pending.running)?;
        if self
            .operation
            .as_ref()
            .is_some_and(|record| record.stage == OperationStage::Applied)
        {
            let head = ui
                .app
                .items
                .installed_history()
                .map(|(_, head)| head.clone());
            if let Some(menu) = &mut self.menu {
                menu.progress_head = head;
            }
        }
        Ok(())
    }

    fn reviewed(
        &mut self,
        ui: &mut UiState,
        visible: bool,
        review: ReviewedChange,
    ) -> Result<(), String> {
        if !visible {
            return Ok(());
        }
        self.candidates
            .retain(|(id, _)| self.recoveries.iter().any(|key| key.operation == *id));
        self.candidates.push((review.id, review.recoverable_inputs));
        let name = if review.revert { "Revert" } else { "Restore" };
        let boundary = self
            .review_label
            .take()
            .unwrap_or_else(|| "Selected retained branch".into());
        let mut prompt = format!("{name}\n{boundary}\nFiles unchanged");
        if let Some(turns) = review.affected_turns {
            prompt.push_str(&format!(
                "\n{turns} {} leave the active branch",
                if turns == 1 {
                    "turn will"
                } else {
                    "turns will"
                },
            ));
        }
        let confirmation = if review.active {
            prompt.push_str("\nCurrent work will stop");
            format!("Stop and {}", name.to_lowercase())
        } else {
            name.into()
        };
        if review.goal {
            prompt.push_str("\nGoal will pause");
        }
        if review.queued > 0 {
            prompt.push_str(&format!("\n{} queued inputs stay held", review.queued));
        }
        self.show(
            ui,
            prompt,
            vec![
                ("Cancel".into(), Action::Close),
                (confirmation, Action::Send(review.command)),
            ],
            false,
        )
    }

    fn operation_result(
        &mut self,
        ui: &mut UiState,
        controls: Option<&ControlSender>,
        visible: bool,
        operation: Option<Operation>,
    ) -> Result<(), String> {
        if let Some(operation) = operation {
            let recovery = if operation.stage == OperationStage::Applied {
                operation.recovery_input.map(|input| (operation.id, input))
            } else {
                None
            };
            self.operation = Some(operation);
            if !self.pending.running
                && let Some((operation, input)) = recovery
                && self.recovery_requested.insert((operation, input))
            {
                return self.send(ui, controls, Command::Recover { operation, input }, visible);
            }
            if visible {
                self.progress(ui)?;
            }
        } else if visible {
            if matches!(self.last, Some(Command::Pending)) {
                let (_, head) = ui
                    .app
                    .items
                    .installed_history()
                    .ok_or("Conversation is still loading")?;
                self.send(
                    ui,
                    controls,
                    Command::Branches {
                        expected: head.clone(),
                        offset: 0,
                    },
                    true,
                )?;
            } else {
                self.show(
                    ui,
                    "Operation unavailable".into(),
                    vec![
                        ("Branches".into(), Action::Overview),
                        ("Close".into(), Action::Close),
                    ],
                    false,
                )?;
            }
        }
        Ok(())
    }

    fn response(
        &mut self,
        ui: &mut UiState,
        editor: &mut InputEditor,
        controls: Option<&ControlSender>,
        result: Result<Response, String>,
    ) -> Result<(), String> {
        let visible = self.visible(ui);
        match result {
            Err(error) => {
                if !visible {
                    ui.app.push_note(error, crate::app::NoteLevel::Error);
                    return Ok(());
                }
                let mut choices = vec![("Close".into(), Action::Close)];
                if let Some(Command::Confirm(request)) = &self.last {
                    choices.push((
                        "Check operation".into(),
                        Action::Send(Command::Status(request.id)),
                    ));
                } else if let Some(Command::RemoteConfirm(request)) = &self.last {
                    choices.push((
                        "Check operation".into(),
                        Action::Send(Command::Status(request.request_id)),
                    ));
                } else if let Some(Command::ForkCreate(request)) = &self.last {
                    choices.push((
                        "Check Fork".into(),
                        Action::Send(Command::ForkStatus(ForkStatusRequest {
                            operation_id: request.operation_id,
                            source: request.review.observed.flow.clone(),
                        })),
                    ));
                } else if let Some(command) = &self.last {
                    choices.push(("Retry".into(), Action::Send(command.clone())));
                }
                self.show(ui, error, choices, false)
            }
            Ok(Response::RemoteWorkflow { row, workflow }) => {
                if visible {
                    ui.wm.modals.form_modal.close();
                    self.menu = None;
                }
                let (index, inserted) = ui.app.items.install_historical_workflow(row, workflow)?;
                if inserted {
                    for previous in ui.app.workflow_run_to_panel.values_mut() {
                        *previous += usize::from(*previous >= index);
                    }
                    if let Some(previous) = &mut ui.app.last_workflow_panel_idx {
                        *previous += usize::from(*previous >= index);
                    }
                    ui.app.sync_workflow_activity();
                    ui.app.hovered_output_node = None;
                    ui.app.hovered_thinking_idx = None;
                    ui.app.items_version = ui.app.items_version.wrapping_add(1);
                    ui.app.mark_visual_dirty();
                }
                if visible {
                    if let Some(handle) = ui.app.workflow_panel_task_handle(index) {
                        ui.open_task_panel_maximized(&handle);
                    }
                }
                Ok(())
            }
            Ok(Response::RemoteWorkflowOutline { row, locator }) => {
                if visible {
                    ui.wm.modals.form_modal.close();
                    self.menu = None;
                    let remote_host = controls.and_then(ControlSender::binding).and_then(
                        |binding| match &binding.flow {
                            crate::control::ViewAddress::Remote { host, .. } => Some(host.clone()),
                            _ => None,
                        },
                    );
                    if let Some(host) =
                        remote_host.filter(|_| ui.app.items.owns_remote_workflow(row, &locator))
                    {
                        let request = crate::flow_hub::RemoteWorkflowRequest::new(host, *locator);
                        ui.app.open_flow_hub = Some(crate::flow_hub::Action::Load(
                            crate::flow_hub::HubRequest::RemoteWorkflowOutline(Box::new(request)),
                        ));
                    }
                }
                Ok(())
            }
            Ok(Response::ForkReview(review)) => {
                if !visible {
                    return Ok(());
                }
                let Some(Command::ForkReview(intent)) = &self.last else {
                    return Ok(());
                };
                let operation_id = Uuid::now_v7();
                let mut choices = vec![("Cancel".into(), Action::Close)];
                for (path, location, label) in [
                    (
                        review.session_project.as_deref(),
                        ForkLocation::SourceProject,
                        "Fork in source project",
                    ),
                    (
                        review.working_directory.as_deref(),
                        ForkLocation::SourceWorkingDirectory,
                        "Fork in source directory",
                    ),
                ] {
                    if let Some(path) = path {
                        choices.push((
                            format!("{label} · {path}"),
                            Action::Send(Command::ForkCreate(Box::new(CreateForkRequest {
                                operation_id,
                                review: (**intent).clone(),
                                source: review.source.clone(),
                                catalog: review.catalog.clone(),
                                asset_copy_bytes: review.asset_copy_bytes,
                                location,
                                title: "Forked session".into(),
                            }))),
                        ));
                    }
                }
                let prompt = if choices.len() == 1 {
                    "The source has no project or working directory available for a Fork".into()
                } else {
                    format!(
                        "Fork Session\n{} history records · {} later turns omitted\nNew Session access · Host operator only",
                        review.history_records, review.excluded_turns
                    )
                };
                self.show(ui, prompt, choices, false)
            }
            Ok(Response::ForkStatus(status)) => {
                if !visible {
                    if let ForkProgress::Ready { destination, .. } = status.progress {
                        ui.app.push_note(
                            format!("Forked Session {} is ready", destination.session_id.0),
                            crate::app::NoteLevel::Info,
                        );
                    }
                    return Ok(());
                }
                let mut choices = vec![("Close".into(), Action::Close)];
                let prompt = match status.progress {
                    ForkProgress::Ready { destination, .. } => {
                        choices.push(("Open new Session".into(), Action::OpenFork(destination)));
                        "Forked Session ready"
                    }
                    ForkProgress::Preparing { .. } => {
                        choices.push((
                            "Check Fork".into(),
                            Action::Send(Command::ForkStatus(ForkStatusRequest {
                                operation_id: status.operation_id,
                                source: status.source,
                            })),
                        ));
                        "Fork is preparing"
                    }
                    ForkProgress::RetryRequired { .. } | ForkProgress::Unseen => {
                        if let Some(request) = self
                            .fork_request
                            .as_ref()
                            .filter(|request| request.operation_id == status.operation_id)
                        {
                            choices.push((
                                "Retry Fork".into(),
                                Action::Send(Command::ForkCreate(request.clone())),
                            ));
                        }
                        "Fork is ready to retry"
                    }
                };
                self.show(ui, prompt.into(), choices, false)
            }
            Ok(Response::Branches(page)) => {
                if !visible {
                    return Ok(());
                }
                let offset = match self.last {
                    Some(Command::Branches { offset, .. }) => offset,
                    _ => return Ok(()),
                };
                let mut choices = Vec::new();
                for (index, branch) in page.branches.iter().enumerate() {
                    let ordinal = offset + index as u64 + 1;
                    if branch.id == page.head.branch {
                        choices.push((format!("● {ordinal} · Current branch"), Action::Close));
                    } else {
                        let action = if ui.app.items.remote.address.is_some() {
                            Action::Send(Command::RemoteReview(Box::new(
                                wire::HistoryReviewRequest {
                                    flow: atman_proto::flows::FlowAddress {
                                        session_id: atman_proto::SessionId(page.flow.session_id.0),
                                        instance_id: page.flow.instance_id.0.0,
                                    },
                                    request_id: Uuid::now_v7(),
                                    expected_head: wire::HistoryHead {
                                        branch: *page.head.branch.as_uuid(),
                                        version: page.head.version.get(),
                                    },
                                    target: wire::HistoryTarget::Restore {
                                        branch: *branch.id.as_uuid(),
                                    },
                                },
                            )))
                        } else {
                            Action::Review {
                                head: page.head.clone(),
                                target: HistoryOperationTarget::Restore { branch: branch.id },
                                label: Some("Selected retained branch".into()),
                            }
                        };
                        choices.push((format!("⑂ {ordinal} · Restore branch"), action));
                    }
                }
                choices.extend(self.draft_choices(ui));
                if let Some(offset) = page.next_offset {
                    choices.push((
                        "Next".into(),
                        Action::Send(Command::Branches {
                            expected: page.head.clone(),
                            offset,
                        }),
                    ));
                }
                if offset > 0 {
                    choices.push((
                        "Previous".into(),
                        Action::Send(Command::Branches {
                            expected: page.head.clone(),
                            offset: offset.saturating_sub(32),
                        }),
                    ));
                }
                choices.push(("Revert to here".into(), Action::Turns(ui.app.items.len())));
                choices.push(("Close".into(), Action::Close));
                self.show(ui, format!("Branches · {}", page.total), choices, false)
            }
            Ok(Response::Review(review)) => self.reviewed(
                ui,
                visible,
                ReviewedChange {
                    id: review.request.id,
                    revert: matches!(review.request.target, HistoryOperationTarget::Revert { .. }),
                    active: review.request.active.is_some(),
                    goal: review.request.goal.is_some(),
                    queued: review.request.queued.len(),
                    affected_turns: review.affected_turns,
                    recoverable_inputs: review.recoverable_inputs,
                    command: Command::Confirm(Box::new(review.request)),
                },
            ),
            Ok(Response::RemoteReview(review)) => self.reviewed(
                ui,
                visible,
                ReviewedChange {
                    id: review.request.request_id,
                    revert: matches!(review.request.target, wire::HistoryTarget::Revert { .. }),
                    active: review.request.active.is_some(),
                    goal: review.request.goal.is_some(),
                    queued: review.request.queued.len(),
                    affected_turns: review.affected_turns,
                    recoverable_inputs: review.recoverable_inputs,
                    command: Command::RemoteConfirm(Box::new(review.request)),
                },
            ),
            Ok(Response::Operation(record)) => {
                self.operation_result(ui, controls, visible, record.map(|record| (*record).into()))
            }
            Ok(Response::RemoteOperation(record)) => {
                self.operation_result(ui, controls, visible, record.map(|record| (*record).into()))
            }
            Ok(Response::Recovered(mut recovered)) => {
                let Some(Command::Recover { operation, input }) = self.last else {
                    crate::render_work::discard(recovered);
                    return Ok(());
                };
                if recovered.operation != operation || recovered.input != input {
                    crate::render_work::discard(recovered);
                    return Err("Recovered input identity changed".into());
                }
                self.candidates.retain(|(id, _)| *id != operation);
                self.candidates
                    .push((operation, std::mem::take(&mut recovered.recoverable_inputs)));
                let flow = self
                    .pending
                    .ticket
                    .as_ref()
                    .and_then(|ticket| match &ticket.binding.flow {
                        crate::control::ViewAddress::Instance(flow)
                        | crate::control::ViewAddress::Remote { flow, .. } => Some(flow),
                        _ => None,
                    })
                    .cloned()
                    .ok_or("Original input view is unavailable")?;
                let key = ui.app.retain_recovered_draft(editor, flow, *recovered);
                if !self.recoveries.contains(&key) {
                    self.recoveries.push(key);
                }
                if visible {
                    self.progress(ui)?;
                }
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{keys::KeyAction, wm::modal::ModalOverlay};

    #[tokio::test]
    async fn history_forms_keep_menu_identity_and_hidden_observation() {
        let mut ui = UiState::new(AppState::new("history menus".into(), None));
        let mut editor = InputEditor::default();
        let mut state = State::default();
        state
            .show(
                &mut ui,
                "old".into(),
                vec![("Close".into(), Action::Close)],
                false,
            )
            .unwrap();
        ui.wm
            .modals
            .form_modal
            .handle_key(&KeyAction::Submit, &mut ui.app, None);
        state
            .show(
                &mut ui,
                "new".into(),
                vec![("Hide".into(), Action::Close)],
                true,
            )
            .unwrap();
        let current = state.menu.as_ref().unwrap().id;
        ui.app.conversation_history = state;
        update(&mut ui, &mut editor, None);
        assert!(ui.wm.modals.form_modal.owns_history(current));
        assert_eq!(
            ui.app.conversation_history.menu.as_ref().unwrap().id,
            current
        );
        assert!(ui.wm.modals.form_modal.history_loading());
        ui.wm
            .modals
            .form_modal
            .handle_key(&KeyAction::Escape, &mut ui.app, None);
        update(&mut ui, &mut editor, None);
        assert!(!ui.wm.modals.form_modal.history_loading());
        ui.app.conversation_history.pending.response = Some(Ok(Response::Operation(None)));
        update(&mut ui, &mut editor, None);
        assert!(
            !ui.wm.modals.form_modal.open,
            "a hidden read cannot reopen the menu"
        );
        assert!(editor.is_untouched());
        let flow = atman_runtime::flow_store::FlowRef {
            session_id: Uuid::now_v7().into(),
            instance_id: atman_runtime::flow_store::FlowInstanceId::now(),
        };
        let operation = Uuid::now_v7();
        let input = Uuid::now_v7();
        let head = HistoryHead::initial(&flow, Uuid::now_v7());
        ui.app.conversation_history.last = Some(Command::Recover { operation, input });
        ui.app.conversation_history.pending.ticket = Some(crate::control::ControlTicket {
            binding: crate::control::ViewBinding {
                view_id: Uuid::now_v7(),
                revision: 1,
                flow: flow.into(),
            },
            request_id: Uuid::now_v7(),
            history_head: Some(head.clone()),
        });
        let mut recovered = InputEditor::default();
        recovered.insert_str("hidden recovery");
        ui.app.conversation_history.pending.response =
            Some(Ok(Response::Recovered(Box::new(PreparedRecovery {
                operation,
                input,
                head,
                editor: recovered,
                quote: None,
                recoverable_inputs: vec![input],
            }))));
        update(&mut ui, &mut editor, None);
        assert!(!ui.wm.modals.form_modal.open);
        assert!(
            editor.is_untouched(),
            "an uninstalled recovery stays outside the current draft"
        );
        assert_eq!(ui.app.conversation_history.recoveries.len(), 1);
        assert_eq!(
            ui.app.conversation_history.candidates,
            vec![(operation, vec![input])]
        );
    }
}
