use std::{sync::Arc, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use atman_client::HttpClient;
use atman_proto::{
    composer::{ComposerModelState, ComposerReasoning},
    flows::FlowAddress,
    questions::*,
};
use atman_runtime::{flow_store::FlowRef, provider::ReasoningSelection};
use atman_tui::{
    RemoteQuestionView, TuiCommand, TuiControl, TuiHandle, TuiSubmission,
    app::NoteLevel,
    control::{BoundControl, ControlReplies, RemoteHost, ViewAddress, ViewBinding},
    model_picker::RemoteModelMatches,
    quick_ask::{Command, HandoffKind, Operation, QuickAsk, Retry},
};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

#[derive(Clone)]
struct Origin {
    host: RemoteHost,
    clients: watch::Receiver<HttpClient>,
    flow: FlowAddress,
    ask: QuickAsk,
    native: super::NativeControls,
}

struct Launch {
    target: QuestionTarget,
    receipt: QuestionStartReceipt,
    delivery: ControlReplies,
    request: Uuid,
}

#[derive(Clone)]
pub(super) struct KeepInstall {
    pub binding: ViewBinding,
    pub request: Uuid,
    target: QuestionTarget,
    receipt: QuestionKeepReceipt,
    ask: QuickAsk,
}

impl KeepInstall {
    pub async fn confirm(&self, client: &HttpClient) -> Result<()> {
        let request = QuestionKeepInstalledRequest {
            question: self.target.clone(),
            keep_request_id: self.request,
            installed: self.receipt.destination.clone(),
        };
        let reply = client.question_keep_installed(&request).await?;
        ensure!(
            matches!(reply.keep, QuestionKeepState::Installed { receipt } if *receipt == self.receipt),
            "Host did not confirm the installed Question"
        );
        self.ask.set_retry(None);
        Ok(())
    }

    pub fn retry(&self) {
        self.ask.set_retry(Some(Retry::Handoff {
            kind: HandoffKind::Keep,
            request_id: self.request,
        }));
    }
}

struct PendingKeep {
    command: QuestionKeepRequest,
    delivery: ControlReplies,
    receipt: Option<QuestionKeepReceipt>,
}

pub(super) fn open(
    host: &RemoteHost,
    clients: watch::Receiver<HttpClient>,
    flow: &FlowAddress,
    ask: QuickAsk,
    native: super::NativeControls,
) -> Result<TuiHandle> {
    ensure!(
        ask.remote_host.as_ref() == Some(host) && wire_flow(&ask.source.flow) == *flow,
        "Quick Ask requires the original displayed Host and Flow"
    );
    let origin = Origin {
        host: host.clone(),
        clients,
        flow: flow.clone(),
        ask,
        native,
    };
    let binding = ViewBinding {
        view_id: Uuid::now_v7(),
        revision: 1,
        flow: origin.ask.address(),
    };
    let (tx, incoming) = mpsc::unbounded_channel();
    let mut handle = TuiHandle::from_question_draft(
        origin.ask.clone(),
        binding.clone(),
        tx,
        atman_tui::settings::SettingsSource::unavailable("Question uses the source Host's model"),
        None,
    )?;
    let (models, updates) = mpsc::unbounded_channel();
    handle.cmd_rx = Some(updates);
    tokio::spawn(draft(origin, binding, incoming, models));
    Ok(handle)
}

async fn draft(
    origin: Origin,
    binding: ViewBinding,
    mut incoming: mpsc::UnboundedReceiver<BoundControl>,
    models: mpsc::UnboundedSender<TuiCommand>,
) {
    publish_models(&origin, None, &models).await;
    let mut accepted = None;
    while let Some(request) = incoming.recv().await {
        if request.ticket.binding != binding {
            continue;
        }
        if super::local_navigation(&request.command) {
            super::navigate_local(&origin.native, request);
            continue;
        }
        match request.command {
            TuiControl::CompleteRemotePaths { prefix, reply } => {
                let client = origin.clients.borrow().clone();
                tokio::spawn(super::projects::complete_paths(
                    client,
                    origin.flow.clone(),
                    prefix,
                    reply,
                ));
            }
            TuiControl::Submit(submission) if accepted.is_none() => {
                let Some(delivery) = request.replies.begin_publication() else {
                    continue;
                };
                match start(
                    &origin,
                    request.ticket.request_id,
                    submission,
                    delivery.clone(),
                )
                .await
                {
                    Ok(launch) => {
                        install_launch(&origin, &binding, &launch).await;
                        accepted = Some(launch);
                    }
                    Err(error) => {
                        let _ = delivery.send(TuiCommand::SubmissionResult {
                            result: Err(format!("{error:#}")),
                        });
                    }
                }
            }
            TuiControl::PreviewInteract(_) => {
                let _ = request.replies.send(TuiCommand::SubmissionResult {
                    result: Err("Preview interactions are unavailable in Quick Ask".into()),
                });
            }
            TuiControl::Question(Command::Retry(Retry::Handoff {
                kind: HandoffKind::Launch,
                request_id,
            })) => {
                if let Some(launch) = accepted
                    .as_ref()
                    .filter(|launch| launch.request == request_id)
                {
                    install_launch(&origin, &binding, launch).await;
                }
            }
            TuiControl::Question(Command::Operate(Operation::Discard, _)) if accepted.is_none() => {
                let _ = request.replies.send(TuiCommand::QuestionOperationResult {
                    operation: Operation::Discard,
                    result: Ok(None),
                });
                break;
            }
            TuiControl::SearchRemoteModels { query, cancel } if accepted.is_none() => {
                search_models(origin.clone(), None, query, cancel, request.replies);
            }
            TuiControl::Question(Command::SwitchModel {
                request_id,
                model,
                effort,
            }) if accepted.is_none() => {
                let result = async {
                    let requested = effort.is_some();
                    let options =
                        model_options(&origin, None, model.clone(), effort, String::new()).await?;
                    let ComposerModelState::Ready {
                        model: resolved,
                        reasoning,
                        ..
                    } = &options.model
                    else {
                        bail!("Model is unavailable on the source Host");
                    };
                    if requested && let Some(error) = &reasoning.error {
                        bail!("{error}");
                    }
                    let resolved = resolved.clone();
                    origin.ask.set_model(resolved.clone());
                    send_models(&origin, options, &models);
                    Ok::<_, anyhow::Error>(resolved)
                }
                .await;
                let _ = request.replies.send(TuiCommand::ModelSwitchResult {
                    request_id,
                    model,
                    result: result.map_err(|error| error.to_string()),
                });
            }
            TuiControl::RequestPromptSuggestion { freshness, .. } => {
                let _ = request.replies.send(TuiCommand::PromptSuggestion {
                    freshness,
                    suggestion: None,
                });
            }
            TuiControl::ReadRemoteSettings { host, request_id } => {
                super::settings::spawn_read_snapshot(host, request_id, request.replies);
            }
            TuiControl::MutateRemoteHost {
                host,
                scope,
                revision,
                account_revision,
                mutation,
            } => {
                super::settings::spawn_mutate_remote_host(
                    host,
                    scope,
                    revision,
                    account_revision,
                    mutation,
                    request.replies,
                );
            }
            TuiControl::MutateModel(mutation) => {
                super::settings::spawn_mutate_local_model(mutation, request.replies);
            }
            TuiControl::MutateProvider(mutation) => {
                super::settings::spawn_mutate_local_provider(mutation, request.replies);
            }
            TuiControl::MutateSettings(mutation) => {
                if let atman_tui::settings::SettingsMutation::PromptSuggestion { enabled } =
                    mutation.action
                {
                    super::mutate_remote_prompt_suggestion(
                        origin.clients.borrow().clone(),
                        mutation,
                        enabled,
                        None,
                        request.replies,
                    );
                } else {
                    super::mutate_local_settings(mutation, request.replies);
                }
            }
            _ => {
                let _ = request.replies.send(TuiCommand::Toast {
                    message: "This action is unavailable for the Question draft".into(),
                    level: NoteLevel::Info,
                });
            }
        }
    }
}

async fn publish_models(
    origin: &Origin,
    target: Option<&QuestionTarget>,
    updates: &mpsc::UnboundedSender<TuiCommand>,
) {
    if let Ok(models) = model_options(
        origin,
        target,
        origin.ask.selected_model(),
        None,
        String::new(),
    )
    .await
    {
        send_models(origin, models, updates);
    }
}

fn search_models(
    origin: Origin,
    target: Option<QuestionTarget>,
    query: String,
    cancel: CancellationToken,
    replies: ControlReplies,
) {
    tokio::spawn(super::model::publish_search(replies, cancel, async move {
        let models = model_options(
            &origin,
            target.as_ref(),
            origin.ask.selected_model(),
            None,
            query,
        )
        .await?;
        Ok(RemoteModelMatches {
            catalog: models
                .catalog
                .context("The Host has no model catalog for this Question")?,
            model_revision: None,
        })
    }));
}

fn send_models(
    origin: &Origin,
    models: QuestionModelOptionsResponse,
    updates: &mpsc::UnboundedSender<TuiCommand>,
) {
    let _ = updates.send(TuiCommand::RemoteQuestionModels {
        question: origin.ask.id,
        models: Arc::new(models),
    });
}

async fn model_options(
    origin: &Origin,
    target: Option<&QuestionTarget>,
    model: String,
    effort: Option<ReasoningSelection>,
    query: String,
) -> Result<QuestionModelOptionsResponse> {
    let client = origin.clients.borrow().clone();
    Ok(client
        .question_model_options(&QuestionModelOptionsRequest {
            flow: origin.flow.clone(),
            question: target.cloned(),
            model,
            reasoning: effort.map(|selection| match selection {
                ReasoningSelection::ProviderDefault => ComposerReasoning::ProviderDefault,
                ReasoningSelection::Disabled => ComposerReasoning::Disabled,
                ReasoningSelection::Auto { execution_mode } => ComposerReasoning::Auto {
                    execution_mode: execution_mode.map(|mode| mode.to_string()),
                },
                ReasoningSelection::Effort {
                    effort,
                    execution_mode,
                } => ComposerReasoning::Effort {
                    effort: effort.to_string(),
                    execution_mode: execution_mode.map(|mode| mode.to_string()),
                },
                ReasoningSelection::BudgetTokens { tokens } => {
                    ComposerReasoning::BudgetTokens { tokens }
                }
            }),
            catalog_query: Some(query),
        })
        .await?)
}

async fn start(
    origin: &Origin,
    request: Uuid,
    submission: TuiSubmission,
    delivery: ControlReplies,
) -> Result<Launch> {
    ensure!(
        submission.control_command().is_none() && submission.intervention().is_none(),
        "Enter a question before sending"
    );
    let client = origin.clients.borrow().clone();
    let identity = QuestionIdentity {
        source: origin.flow.clone(),
        question_id: origin.ask.id,
        request_id: request,
    };
    let status = client
        .question_status(&QuestionStatusRequest {
            identity: identity.clone(),
            owner_generation: None,
        })
        .await?;
    let owner_generation = status
        .owner_generation
        .context("The source Session is unavailable")?;
    let active = super::conversation_page(&client, &origin.flow, None, None).await?;
    ensure!(
        active.head.branch == *origin.ask.source.branch.as_uuid(),
        "The source branch changed. Open a new Quick Ask"
    );
    let effort = submission.reasoning.as_ref().map(ToString::to_string);
    let start = StartQuestionRequest {
        identity: identity.clone(),
        owner_generation,
        expected_head: active.head,
        observed: active.source,
        user: super::submission_content(submission, None)?,
        model: origin.ask.selected_model(),
        effort,
    };
    let receipt = match client.start_question(&start).await {
        Ok(response) => response.receipt,
        Err(error @ atman_client::ClientError::Transport(_)) => {
            let status = client
                .question_status(&QuestionStatusRequest {
                    identity: identity.clone(),
                    owner_generation: Some(owner_generation),
                })
                .await?;
            match status.attempt {
                QuestionStartState::Accepted { receipt } => *receipt,
                _ => return Err(error.into()),
            }
        }
        Err(error) => return Err(error.into()),
    };
    ensure!(
        receipt.source.flow == origin.flow
            && receipt.source.branch == *origin.ask.source.branch.as_uuid(),
        "Host started a Question from a different source"
    );
    origin
        .ask
        .captured(atman_runtime::flow_store::source_capture::SourceSelection {
            flow: origin.ask.source.flow.clone(),
            branch: receipt.source.branch.into(),
            cursor: core_receipt(&receipt.source.cursor),
        });
    Ok(Launch {
        target: QuestionTarget {
            identity,
            owner_generation,
            host_generation: receipt.launch.host_generation,
        },
        receipt,
        delivery,
        request,
    })
}

async fn install_launch(origin: &Origin, binding: &ViewBinding, launch: &Launch) {
    let result = async {
        let mut projection = Capture::default();
        let client = origin.clients.borrow().clone();
        projection
            .read_through(&client, &launch.target, &launch.receipt.accepted)
            .await?;
        let view = projection
            .snapshot()
            .context("Host has not published the accepted question")?;
        let (updates, latest) = watch::channel(Arc::new(view));
        let flow = core_flow(&FlowAddress {
            session_id: origin.flow.session_id.clone(),
            instance_id: launch.receipt.launch.flow_id,
        });
        let binding = ViewBinding {
            view_id: binding.view_id,
            revision: binding
                .revision
                .checked_add(1)
                .context("Question binding exhausted")?,
            flow: ViewAddress::Remote {
                host: origin.host.clone(),
                flow,
            },
        };
        let (tx, incoming) = mpsc::unbounded_channel();
        let mut handle =
            TuiHandle::from_remote_question(origin.ask.clone(), latest, binding.clone(), tx, None)?;
        let (models, commands) = mpsc::unbounded_channel();
        handle.cmd_rx = Some(commands);
        tokio::spawn(observe(
            origin.clients.clone(),
            launch.target.clone(),
            updates,
            projection,
        ));
        tokio::spawn(live(
            origin.clone(),
            binding,
            launch.target.clone(),
            incoming,
            models,
        ));
        Ok::<_, anyhow::Error>(handle)
    }
    .await;
    let command = match result {
        Ok(attachment) => TuiCommand::QuestionHandoff {
            request_id: launch.request,
            kind: HandoffKind::Launch,
            attachment: Box::new(attachment),
        },
        Err(error) => TuiCommand::QuestionHandoffFailed {
            request_id: launch.request,
            kind: HandoffKind::Launch,
            error: format!("{error:#}"),
        },
    };
    let _ = launch.delivery.send(command);
}

#[derive(Default)]
struct Capture {
    position: Option<QuestionPosition>,
    batches: Arc<Vec<Arc<QuestionTranscriptBatch>>>,
    drafts: Option<Arc<QuestionDraftSnapshot>>,
    running: bool,
}

impl Capture {
    fn snapshot(&self) -> Option<RemoteQuestionView> {
        Some(RemoteQuestionView {
            position: self.position.clone()?,
            batches: self.batches.clone(),
            drafts: self.drafts.clone(),
            running: self.running,
            disconnected: None,
        })
    }

    async fn read_through(
        &mut self,
        client: &HttpClient,
        target: &QuestionTarget,
        accepted: &QuestionPosition,
    ) -> Result<()> {
        loop {
            let more = self.read(client, target, false).await?;
            if self
                .position
                .as_ref()
                .is_some_and(|current| covers(current, accepted))
            {
                return Ok(());
            }
            ensure!(
                more,
                "Question transcript has not reached its accepted input"
            );
        }
    }

    async fn read(
        &mut self,
        client: &HttpClient,
        target: &QuestionTarget,
        wait: bool,
    ) -> Result<bool> {
        let observed = client
            .observe_question(&ReadQuestionObservationRequest {
                page: ReadQuestionTranscriptRequest {
                    identity: target.identity.clone(),
                    owner_generation: target.owner_generation,
                    host_generation: target.host_generation,
                    after: self.position.clone(),
                    limit: 32,
                    wait,
                },
                known: self.drafts.as_ref().map(|drafts| drafts.edition.clone()),
            })
            .await?;
        let QuestionTranscriptState::Ready {
            batches,
            next,
            has_more,
        } = observed.page.transcript
        else {
            bail!("Question transcript is unavailable on the original Host");
        };
        let mut previous = self.position.as_ref();
        for batch in &batches {
            ensure!(
                previous
                    .is_none_or(|last| batch.receipt.sequence > last.sequence
                        && covers(&batch.receipt, last)),
                "Host returned a discontinuous Question transcript"
            );
            previous = Some(&batch.receipt);
        }
        ensure!(
            next.as_ref() == previous,
            "Question page ended at a different publication"
        );
        if !batches.is_empty() {
            Arc::make_mut(&mut self.batches).extend(batches.into_iter().map(Arc::new));
        }
        self.position = next;
        if let Some(drafts) = observed.drafts {
            self.running = drafts.active.is_some();
            self.drafts = Some(Arc::new(drafts));
        }
        Ok(has_more)
    }
}

async fn observe(
    clients: watch::Receiver<HttpClient>,
    target: QuestionTarget,
    updates: watch::Sender<Arc<RemoteQuestionView>>,
    mut capture: Capture,
) {
    let mut catalog_changes = super::subscribe_host_catalog_changes();
    let mut backoff = Duration::from_secs(1);
    loop {
        let client = clients.borrow().clone();
        let next = tokio::select! {
            _ = updates.closed() => return,
            next = capture.read(&client, &target, true) => next,
        };
        match next {
            Ok(_) => {
                backoff = Duration::from_secs(1);
                if let Some(view) = capture.snapshot() {
                    updates.send_replace(Arc::new(view));
                }
            }
            Err(error) => {
                let permanent = super::is_permanent_reconnect_error(&error);
                let message = if permanent {
                    format!("{error:#} (reconnect paused — update host config to retry)")
                } else {
                    format!("{error:#}")
                };
                updates.send_modify(|view| {
                    let view = Arc::make_mut(view);
                    view.disconnected = Some(message);
                    view.running = false;
                });
                if permanent {
                    tokio::select! {
                        _ = updates.closed() => return,
                        changed = catalog_changes.changed() => {
                            if changed.is_err() {
                                return;
                            }
                            backoff = Duration::from_secs(1);
                        }
                    }
                } else {
                    tokio::select! {
                        _ = updates.closed() => return,
                        changed = catalog_changes.changed() => {
                            if changed.is_ok() {
                                backoff = Duration::from_secs(1);
                            }
                        }
                        _ = tokio::time::sleep(backoff) => {
                            backoff = (backoff * 2).min(Duration::from_secs(15));
                        }
                    }
                }
            }
        }
    }
}

async fn live(
    origin: Origin,
    binding: ViewBinding,
    target: QuestionTarget,
    mut incoming: mpsc::UnboundedReceiver<BoundControl>,
    models: mpsc::UnboundedSender<TuiCommand>,
) {
    let models_init_origin = origin.clone();
    let models_init_target = target.clone();
    let models_init_tx = models.clone();
    tokio::spawn(async move {
        publish_models(
            &models_init_origin,
            Some(&models_init_target),
            &models_init_tx,
        )
        .await;
    });
    let mut keeping: Option<PendingKeep> = None;
    let mut keep_in_flight = false;
    let (keep_done_tx, mut keep_done_rx) = mpsc::unbounded_channel::<Option<PendingKeep>>();
    let (discarded_tx, mut discarded_rx) = watch::channel(false);
    loop {
        let request = tokio::select! {
            biased;
            changed = discarded_rx.changed() => {
                if changed.is_err() || *discarded_rx.borrow() {
                    break;
                }
                continue;
            }
            returned = keep_done_rx.recv() => {
                keep_in_flight = false;
                keeping = returned.flatten();
                continue;
            }
            next = incoming.recv() => {
                let Some(request) = next else {
                    break;
                };
                request
            }
        };
        if request.ticket.binding != binding {
            continue;
        }
        if super::local_navigation(&request.command) {
            super::navigate_local(&origin.native, request);
            continue;
        }
        let client = origin.clients.borrow().clone();
        match request.command {
            TuiControl::CompleteRemotePaths { prefix, reply } => {
                tokio::spawn(super::projects::complete_paths(
                    client,
                    origin.flow.clone(),
                    prefix,
                    reply,
                ));
            }
            TuiControl::Question(Command::Installed {
                kind: HandoffKind::Launch,
                ..
            }) => {}
            TuiControl::Submit(submission) => {
                let Some(replies) = request.replies.begin_publication() else {
                    continue;
                };
                let ask = origin.ask.clone();
                let target = target.clone();
                let request_id = request.ticket.request_id;
                tokio::spawn(async move {
                    let result = followup(&client, &ask, &target, request_id, submission).await;
                    let _ = replies.send(TuiCommand::SubmissionResult {
                        result: result.map_err(|error| format!("{error:#}")),
                    });
                });
            }
            TuiControl::PreviewInteract(_) => {
                let _ = request.replies.send(TuiCommand::SubmissionResult {
                    result: Err("Preview interactions are unavailable in Quick Ask".into()),
                });
            }
            TuiControl::CancelFlow | TuiControl::HardStop => {
                let target = target.clone();
                let request_id = request.ticket.request_id;
                let replies = request.replies;
                tokio::spawn(async move {
                    if let Err(error) = stop(&client, &target, request_id).await {
                        let _ = replies.send(TuiCommand::Toast {
                            message: error.to_string(),
                            level: NoteLevel::Warn,
                        });
                    }
                });
            }
            TuiControl::Question(Command::Operate(Operation::Keep, _))
                if keeping.is_none() && !keep_in_flight =>
            {
                let Some(delivery) = request.replies.begin_publication() else {
                    continue;
                };
                let Some(expected) = origin.ask.remote_position() else {
                    let _ = delivery.send(TuiCommand::QuestionOperationResult {
                        operation: Operation::Keep,
                        result: Err("Wait for the Question transcript".into()),
                    });
                    continue;
                };
                let mut pending = PendingKeep {
                    command: QuestionKeepRequest {
                        question: target.clone(),
                        keep_request_id: request.ticket.request_id,
                        expected,
                    },
                    delivery,
                    receipt: None,
                };
                keep_in_flight = true;
                let keep_origin = origin.clone();
                let keep_binding = binding.clone();
                let done = keep_done_tx.clone();
                tokio::spawn(async move {
                    let retained = keep(&keep_origin, &keep_binding, &client, &mut pending).await;
                    let _ = done.send(retained.then_some(pending));
                });
            }
            TuiControl::Question(Command::Retry(Retry::Handoff {
                kind: HandoffKind::Keep,
                request_id,
            })) if !keep_in_flight => {
                if keeping
                    .as_ref()
                    .is_some_and(|pending| pending.command.keep_request_id == request_id)
                    && let Some(mut pending) = keeping.take()
                {
                    keep_in_flight = true;
                    let keep_origin = origin.clone();
                    let keep_binding = binding.clone();
                    let done = keep_done_tx.clone();
                    tokio::spawn(async move {
                        let retained =
                            keep(&keep_origin, &keep_binding, &client, &mut pending).await;
                        let _ = done.send(retained.then_some(pending));
                    });
                }
            }
            TuiControl::Question(Command::Operate(Operation::Refresh, effort)) => {
                let Some(replies) = request.replies.begin_publication() else {
                    continue;
                };
                let origin = origin.clone();
                let target = target.clone();
                let request_id = request.ticket.request_id;
                tokio::spawn(async move {
                    let result = refresh(
                        &client,
                        &origin,
                        &target,
                        request_id,
                        effort.map(|value| value.to_string()),
                    )
                    .await;
                    let _ = replies.send(TuiCommand::QuestionOperationResult {
                        operation: Operation::Refresh,
                        result: result.map(Some).map_err(|error| format!("{error:#}")),
                    });
                });
            }
            TuiControl::SearchRemoteModels { query, cancel } => {
                search_models(
                    origin.clone(),
                    Some(target.clone()),
                    query,
                    cancel,
                    request.replies,
                );
            }
            TuiControl::Question(Command::SwitchModel {
                request_id,
                model,
                effort,
            }) => {
                let origin = origin.clone();
                let target = target.clone();
                let models = models.clone();
                let replies = request.replies;
                tokio::spawn(async move {
                    let result = async {
                        let expected = origin
                            .ask
                            .remote_position()
                            .context("Wait for the Question transcript")?;
                        let response = client
                            .question_model_check(&QuestionModelCheckRequest {
                                question: target.clone(),
                                expected,
                                model: model.clone(),
                                effort: effort.map(|value| value.to_string()),
                            })
                            .await?;
                        origin.ask.set_model(response.model.clone());
                        publish_models(&origin, Some(&target), &models).await;
                        Ok::<_, anyhow::Error>(response.model)
                    }
                    .await;
                    let _ = replies.send(TuiCommand::ModelSwitchResult {
                        request_id,
                        model,
                        result: result.map_err(|error| error.to_string()),
                    });
                });
            }
            TuiControl::Question(Command::Operate(Operation::Discard, _)) => {
                let Some(replies) = request.replies.begin_publication() else {
                    continue;
                };
                let ask = origin.ask.clone();
                let target = target.clone();
                let request_id = request.ticket.request_id;
                let discarded = discarded_tx.clone();
                tokio::spawn(async move {
                    let result = discard(&client, &ask, &target, request_id).await;
                    let done = result.is_ok();
                    let _ = replies.send(TuiCommand::QuestionOperationResult {
                        operation: Operation::Discard,
                        result: result.map(|()| None).map_err(|error| error.to_string()),
                    });
                    if done {
                        let _ = discarded.send(true);
                    }
                });
            }
            TuiControl::RequestPromptSuggestion {
                freshness,
                cancellation,
            } => {
                let target = target.clone();
                let replies = request.replies;
                tokio::spawn(async move {
                    let suggestion = match &freshness {
                        atman_runtime::prompt_suggestion::FreshnessKey::Transient(
                            atman_runtime::flow_store::position::FlowPosition::Transient {
                                transient,
                            },
                        ) => {
                            let req = atman_proto::questions::QuestionPromptSuggestionRequest {
                                question: target,
                                observed: QuestionPosition {
                                    host_generation: transient.host_generation,
                                    flow_id: transient.flow_id,
                                    sequence: transient.sequence,
                                    digest: transient.digest.clone(),
                                },
                            };
                            tokio::select! {
                                biased;
                                _ = cancellation.cancelled() => return,
                                result = client.question_prompt_suggestion(&req) => {
                                    result.ok().and_then(|resp| resp.suggestion)
                                }
                            }
                        }
                        _ => None,
                    };
                    let _ = replies.send(TuiCommand::PromptSuggestion {
                        freshness,
                        suggestion,
                    });
                });
            }
            TuiControl::ReadRemoteSettings { host, request_id } => {
                super::settings::spawn_read_snapshot(host, request_id, request.replies);
            }
            TuiControl::MutateRemoteHost {
                host,
                scope,
                revision,
                account_revision,
                mutation,
            } => {
                super::settings::spawn_mutate_remote_host(
                    host,
                    scope,
                    revision,
                    account_revision,
                    mutation,
                    request.replies,
                );
            }
            TuiControl::MutateModel(mutation) => {
                super::settings::spawn_mutate_local_model(mutation, request.replies);
            }
            TuiControl::MutateProvider(mutation) => {
                super::settings::spawn_mutate_local_provider(mutation, request.replies);
            }
            TuiControl::MutateSettings(mutation) => {
                if let atman_tui::settings::SettingsMutation::PromptSuggestion { enabled } =
                    mutation.action
                {
                    super::mutate_remote_prompt_suggestion(
                        client.clone(),
                        mutation,
                        enabled,
                        None,
                        request.replies,
                    );
                } else {
                    super::mutate_local_settings(mutation, request.replies);
                }
            }
            _ => {
                let _ = request.replies.send(TuiCommand::Toast {
                    message: "This action is unavailable for the remote Question".into(),
                    level: NoteLevel::Info,
                });
            }
        }
    }
}

async fn keep(
    origin: &Origin,
    binding: &ViewBinding,
    client: &HttpClient,
    pending: &mut PendingKeep,
) -> bool {
    let request_id = pending.command.keep_request_id;
    let result = async {
        if pending.receipt.is_none() {
            let status = QuestionKeepStatusRequest {
                question: pending.command.question.clone(),
                keep_request_id: request_id,
            };
            let mut reply = match client.keep_question(&pending.command).await {
                Ok(reply) => reply,
                Err(atman_client::ClientError::Transport(_)) => {
                    origin.ask.set_retention_pending(true);
                    client.question_keep_status(&status).await?
                }
                Err(error) => return Err(error.into()),
            };
            let receipt = tokio::time::timeout(Duration::from_secs(8), async {
                loop {
                    match reply.keep {
                        QuestionKeepState::Published { receipt }
                        | QuestionKeepState::Installed { receipt } => {
                            origin.ask.set_retention_pending(true);
                            return Ok(*receipt);
                        }
                        QuestionKeepState::Pending => origin.ask.set_retention_pending(true),
                        QuestionKeepState::Unseen => bail!("Host has not confirmed retention"),
                        QuestionKeepState::Retired => {
                            origin.ask.set_retention_pending(false);
                            bail!("Host retired the Question before retention");
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    reply = client.question_keep_status(&status).await?;
                }
            })
            .await
            .context("Question retention is still pending")??;
            ensure!(
                receipt.source == pending.command.expected
                    && receipt.flow.session_id == origin.flow.session_id
                    && receipt.destination.journal_id == receipt.flow.instance_id
                    && receipt.flow.instance_id == receipt.source.flow_id,
                "Retained Question publication differs from the observed source"
            );
            origin
                .ask
                .set_retention(atman_runtime::flow_store::retention::RetentionReceipt {
                    request: request_id,
                    flow: core_flow(&receipt.flow),
                    source: atman_runtime::flow_store::position::TransientPosition {
                        host_generation: receipt.source.host_generation,
                        flow_id: receipt.source.flow_id,
                        sequence: receipt.source.sequence,
                        digest: receipt.source.digest.clone(),
                    },
                    destination: core_receipt(&receipt.destination),
                    outputs_digest: receipt.outputs_digest.clone(),
                });
            pending.receipt = Some(receipt);
        }
        let receipt = pending.receipt.clone().expect("validated retention");
        let destination = ViewBinding {
            view_id: binding.view_id,
            revision: binding
                .revision
                .checked_add(1)
                .context("Question binding exhausted")?,
            flow: ViewAddress::Remote {
                host: origin.host.clone(),
                flow: core_flow(&receipt.flow),
            },
        };
        let install = KeepInstall {
            binding: destination,
            request: request_id,
            target: pending.command.question.clone(),
            receipt: receipt.clone(),
            ask: origin.ask.clone(),
        };
        let mut attachment = super::attach_with_keep(
            &origin.host.alias,
            Some(receipt.flow.session_id.0),
            Some(origin.host.profile),
            Some(receipt.flow.instance_id),
            origin.native.clone(),
            Some(install),
        )
        .await?;
        attachment.quick_ask = Some(origin.ask.clone());
        Ok::<_, anyhow::Error>(attachment)
    }
    .await;
    let retain = result.is_ok() || origin.ask.retention_pending();
    let command = match result {
        Ok(attachment) => TuiCommand::QuestionHandoff {
            request_id,
            kind: HandoffKind::Keep,
            attachment: Box::new(attachment),
        },
        Err(error) if retain => TuiCommand::QuestionHandoffFailed {
            request_id,
            kind: HandoffKind::Keep,
            error: format!("{error:#}"),
        },
        Err(error) => TuiCommand::QuestionOperationResult {
            operation: Operation::Keep,
            result: Err(format!("{error:#}")),
        },
    };
    let _ = pending.delivery.send(command);
    retain
}

async fn refresh(
    client: &HttpClient,
    origin: &Origin,
    target: &QuestionTarget,
    request: Uuid,
    effort: Option<String>,
) -> Result<atman_runtime::flow_store::source_capture::SourceSelection> {
    let expected = origin
        .ask
        .remote_position()
        .context("Wait for the Question transcript")?;
    let source = super::conversation_page(client, &origin.flow, None, None).await?;
    ensure!(
        source.head.branch == *origin.ask.source.branch.as_uuid(),
        "The original source branch is no longer selected"
    );
    let response = client
        .refresh_question(&QuestionRefreshRequest {
            question: target.clone(),
            refresh_request_id: request,
            expected,
            source_head: source.head,
            observed_source: source.source,
            model: origin.ask.selected_model(),
            effort,
        })
        .await?;
    Ok(atman_runtime::flow_store::source_capture::SourceSelection {
        flow: origin.ask.source.flow.clone(),
        branch: response.receipt.source.branch.into(),
        cursor: core_receipt(&response.receipt.source.cursor),
    })
}

async fn followup(
    client: &HttpClient,
    ask: &QuickAsk,
    target: &QuestionTarget,
    id: Uuid,
    submission: TuiSubmission,
) -> Result<()> {
    if submission.control_command() == Some(":cancel") {
        return stop(client, target, id).await;
    }
    ensure!(
        submission.control_command().is_none() && submission.intervention().is_none(),
        "Enter a question before sending"
    );
    let observed = ask
        .remote_position()
        .context("Wait for Quick Ask to load before following up")?;
    let effort = submission.reasoning.as_ref().map(ToString::to_string);
    match client
        .followup_question(&QuestionFollowupRequest {
            question: target.clone(),
            followup_request_id: id,
            observed,
            user: super::submission_content(submission, None)?,
            model: ask.selected_model(),
            effort,
        })
        .await
    {
        Ok(_) => Ok(()),
        Err(error @ atman_client::ClientError::Transport(_)) => {
            let status = client
                .question_followup_status(&QuestionFollowupStatusRequest {
                    question: target.clone(),
                    followup_request_id: id,
                })
                .await?;
            if matches!(status.followup, QuestionFollowupState::Observed { .. }) {
                Ok(())
            } else {
                Err(error.into())
            }
        }
        Err(error) => Err(error.into()),
    }
}

async fn stop(client: &HttpClient, target: &QuestionTarget, id: Uuid) -> Result<()> {
    let state = client
        .question_execution(&QuestionExecutionRequest {
            question: target.clone(),
            stop_request_id: None,
        })
        .await?;
    let QuestionExecutionState::Observed { observation } = state.execution else {
        bail!("Question is unavailable");
    };
    let lease = observation
        .stoppable
        .context("Question does not have an active turn to stop")?;
    client
        .stop_question(&QuestionStopRequest {
            question: target.clone(),
            stop_request_id: id,
            expected_revision: observation.revision,
            lease,
        })
        .await?;
    Ok(())
}

async fn discard(
    client: &HttpClient,
    ask: &QuickAsk,
    target: &QuestionTarget,
    id: Uuid,
) -> Result<()> {
    let observed = ask
        .remote_position()
        .context("Wait for the Question to load before discarding it")?;
    let request = QuestionDiscardRequest {
        question: target.clone(),
        discard_request_id: id,
        observed,
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let state = client.discard_question(&request).await?;
            match state.discard {
                QuestionDiscardState::Discarded => break Ok(()),
                QuestionDiscardState::Draining => {
                    tokio::time::sleep(Duration::from_millis(100)).await
                }
                _ => bail!("Host did not confirm that the Question was discarded"),
            }
        }
    })
    .await
    .context("Host did not finish discarding the Question")?
}

fn covers(position: &QuestionPosition, earlier: &QuestionPosition) -> bool {
    position.host_generation == earlier.host_generation
        && position.flow_id == earlier.flow_id
        && (position.sequence > earlier.sequence || position == earlier)
}

fn wire_flow(flow: &FlowRef) -> FlowAddress {
    FlowAddress {
        session_id: atman_proto::SessionId(flow.session_id.0),
        instance_id: flow.instance_id.0.0,
    }
}

fn core_flow(flow: &FlowAddress) -> FlowRef {
    FlowRef {
        session_id: flow.session_id.0.into(),
        instance_id: atman_rt::FlowInstanceId(flow.instance_id.into()),
    }
}

fn core_receipt(
    cursor: &atman_proto::flows::FlowCursor,
) -> atman_runtime::event_log::journal::CommitReceipt {
    atman_runtime::event_log::journal::CommitReceipt {
        journal_id: cursor.journal_id,
        sequence: cursor.sequence,
        digest: cursor.digest.clone(),
    }
}
